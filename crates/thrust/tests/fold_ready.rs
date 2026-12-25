//! `merge.foldReady`: two ready tasks that would edit the same files become one before a session
//! starts on either.

mod common;

use common::*;
use serde_json::{Value, json};
use thrust_board::service::Service;
use thrust_board::service::fold::Folded;
use thrust_core::plan::PlannedTask;
use thrust_core::state::{BoardStatus, TaskStatus};

fn sized(key: &str, deps: &[&str], scope: &str, minutes: u32) -> PlannedTask {
    let mut t = planned_in(key, deps, scope);
    t.extra.insert(
        "estimate".into(),
        json!({"low": 1, "mode": minutes, "high": 90}),
    );
    t
}

fn board(svc: &Service<'_>, tasks: Vec<PlannedTask>) -> String {
    let id = create(svc, "/r", "B", tasks, None).board.id;
    assert_eq!(svc.fold_ready(&id).unwrap(), None, "a draft is left alone");
    svc.start(&id).unwrap();
    id
}

fn folded(into: &str, folded: &str) -> Option<Folded> {
    Some(Folded {
        into: into.into(),
        folded: folded.into(),
    })
}

fn notes(svc: &Service<'_>, board: &str) -> Vec<Value> {
    events(svc.store(), board)
        .into_iter()
        .filter(|e| e.1 == "task.note")
        .map(|e| e.4)
        .collect()
}

#[test]
fn a_ready_pair_becomes_one_task_and_its_followers_wait_for_that_one() {
    let f = setup();
    let svc = f.svc();
    let b = board(
        &svc,
        vec![
            sized("a", &[], "shared", 16),
            sized("b", &[], "shared", 16),
            sized("after", &["a", "b"], "after", 5),
            sized("last", &["b"], "last", 5),
        ],
    );
    assert_eq!(svc.fold_ready(&b).unwrap(), folded("a", "b"));

    let (a, gone) = (task_by_key(&svc, &b, "a"), task_by_key(&svc, &b, "b"));
    assert_eq!(a.status, TaskStatus::Ready);
    assert_eq!(a.title, "Task a; Task b");
    assert!(a.acceptance.contains("do a") && a.acceptance.contains("do b"));
    assert_eq!(a.write_scope, ["src/shared/**"]);
    assert_eq!(gone.status, TaskStatus::Cancelled);
    assert_eq!(gone.reason.as_deref(), Some("folded into a"));
    for key in ["after", "last"] {
        let t = task_by_key(&svc, &b, key);
        assert_eq!(t.depends_on, std::slice::from_ref(&a.id), "{key}");
        assert_eq!(t.status, TaskStatus::Pending, "{key}");
    }
    let notes = notes(&svc, &b);
    assert_eq!(notes.len(), 2, "{notes:?}");
    assert_eq!(notes[1]["text"], "took in the work of b");
    assert_eq!(svc.show(&b).unwrap().board.status, BoardStatus::Running);
    assert_eq!(svc.fold_ready(&b).unwrap(), None);
}

#[test]
fn a_task_takes_in_only_one_other() {
    let f = setup();
    let svc = f.svc();
    let b = board(
        &svc,
        ["a", "b", "c", "d", "e"]
            .iter()
            .map(|k| sized(k, &[], "shared", 5))
            .collect(),
    );
    assert_eq!(svc.fold_ready(&b).unwrap(), folded("a", "b"));
    assert_eq!(svc.fold_ready(&b).unwrap(), folded("c", "d"));
    assert_eq!(svc.fold_ready(&b).unwrap(), None);
    assert_eq!(task_by_key(&svc, &b, "e").status, TaskStatus::Ready);
}

#[test]
fn a_claimed_task_a_fix_and_a_pair_too_big_stay_as_they_are() {
    let f = setup();
    let svc = f.svc();
    let b = board(
        &svc,
        vec![
            sized("a", &[], "claimed", 5),
            sized("b", &[], "claimed", 5),
            sized("c", &[], "big", 30),
            sized("d", &[], "big", 30),
            sized("e", &[], "fix", 5),
            sized("e-fix-1", &[], "fix", 5),
        ],
    );
    let a = task_by_key(&svc, &b, "a").id;
    force_status(svc.store(), &a, "running");
    assert_eq!(svc.fold_ready(&b).unwrap(), None);
    assert!(notes(&svc, &b).is_empty());
    force_status(svc.store(), &a, "ready");
    assert_eq!(svc.fold_ready(&b).unwrap(), folded("a", "b"));
}
