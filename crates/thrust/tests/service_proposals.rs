//! Task proposals: validation, duplicates, caps, accept and dismiss.

mod common;

use std::sync::{Arc, Barrier};

use common::*;
use thrust_board::service::{
    Code, MAX_OPEN_PER_BOARD, MAX_OPEN_PER_SESSION, NewProposal, Proposal, ProposalOp,
    ProposalStatus,
};
use thrust_core::plan::PlannedTask;
use thrust_core::state::TaskStatus;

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

/// A started board with one webhook task and one unrelated one.
fn seed() -> (Fixture, String) {
    let f = setup();
    let id = {
        let svc = f.svc();
        let id = create(
            &svc,
            "/r",
            "B",
            vec![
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
            ],
            None,
        )
        .board
        .id;
        svc.start(&id).unwrap();
        id
    };
    (f, id)
}

fn add(i: usize) -> NewProposal {
    NewProposal {
        op: ProposalOp::Add,
        task_id: None,
        title: Some(format!("gizmo{i} frobnicate{i}")),
        acceptance: Some(format!("widget{i} sprocket{i} works")),
        write_scope: Some(vec![format!("src/p{i}/**")]),
        depends_on_keys: vec![],
        reason: "found while working".into(),
    }
}

fn update(task_id: &str) -> NewProposal {
    NewProposal {
        op: ProposalOp::Update,
        task_id: Some(task_id.into()),
        title: Some("Add rate limiting per client".into()),
        acceptance: Some("requests are limited per client".into()),
        write_scope: Some(vec!["src/limits/**".into()]),
        depends_on_keys: vec![],
        reason: "scope was wrong".into(),
    }
}

fn open_count(f: &Fixture, board: &str) -> usize {
    f.svc()
        .proposals(board, Some(ProposalStatus::Proposed))
        .unwrap()
        .len()
}

#[test]
fn propose_add_stores_proposed_and_emits_event() {
    let (f, id) = seed();
    let p = f.svc().propose(&id, "w1", None, &add(1)).unwrap();
    assert_eq!(p.status, ProposalStatus::Proposed);
    assert!(p.id.starts_with("p_"));
    assert_eq!(p.proposed_by, "w1");
    assert_eq!(p.duplicate_of, None);
    assert!(event_types(&f.store, &id).contains(&"proposal.created".to_string()));
    assert_eq!(f.svc().proposals(&id, None).unwrap(), vec![p]);
}

#[test]
fn propose_validates_like_task_add() {
    let (f, id) = seed();
    let svc = f.svc();
    let rate = task_by_key(&svc, &id, "rate").id;
    let bad = |mutate: fn(&mut NewProposal)| {
        let mut p = add(1);
        mutate(&mut p);
        expect_err(svc.propose(&id, "w1", None, &p), Code::Invalid)
    };
    bad(|p| p.title = Some("  ".into()));
    bad(|p| p.title = None);
    bad(|p| p.acceptance = Some(String::new()));
    bad(|p| p.write_scope = Some(vec!["../escape/**".into()]));
    bad(|p| p.write_scope = Some(vec![]));
    bad(|p| p.depends_on_keys = vec!["nope".into()]);
    bad(|p| p.reason = " ".into());

    let mut p = update("t_missing");
    expect_err(svc.propose(&id, "w1", None, &p), Code::NotFound);
    p = update(&rate);
    p.title = None;
    p.acceptance = None;
    p.write_scope = None;
    expect_err(svc.propose(&id, "w1", None, &p), Code::Invalid);
    assert!(svc.proposals(&id, None).unwrap().is_empty());
    // A valid dependency key is accepted.
    let mut ok = add(2);
    ok.depends_on_keys = vec!["rate".into()];
    svc.propose(&id, "w1", None, &ok).unwrap();
}

#[test]
fn propose_strong_match_is_duplicate() {
    let (f, id) = seed();
    let svc = f.svc();
    let hooks = task_by_key(&svc, &id, "hooks");
    let same = NewProposal {
        title: Some(hooks.title.clone()),
        acceptance: Some(hooks.acceptance.clone()),
        write_scope: Some(hooks.write_scope.clone()),
        ..add(1)
    };
    let d = svc.propose(&id, "w1", None, &same).unwrap();
    assert_eq!(d.status, ProposalStatus::Duplicate);
    assert_eq!(d.duplicate_of.as_deref(), Some(hooks.id.as_str()));

    let fresh = svc.propose(&id, "w1", None, &add(3)).unwrap();
    assert_eq!(fresh.status, ProposalStatus::Proposed);
    let again = svc.propose(&id, "w2", None, &add(3)).unwrap();
    assert_eq!(again.status, ProposalStatus::Duplicate);
    assert_eq!(again.duplicate_of.as_deref(), Some(fresh.id.as_str()));
}

#[test]
fn propose_weak_match_sets_possible_duplicate() {
    let (f, id) = seed();
    let svc = f.svc();
    let hooks = task_by_key(&svc, &id, "hooks").id;
    let mut p = add(1);
    p.write_scope = Some(vec!["src/webhooks/**".into()]);
    let p = svc.propose(&id, "w1", None, &p).unwrap();
    assert_eq!(p.status, ProposalStatus::Proposed);
    assert_eq!(p.possible_duplicate_of.as_deref(), Some(hooks.as_str()));
    assert_eq!(p.duplicate_of, None);
}

#[test]
fn propose_caps() {
    let (f, id) = seed();
    let svc = f.svc();
    for i in 0..MAX_OPEN_PER_SESSION {
        svc.propose(&id, "w1", None, &add(i)).unwrap();
    }
    let e = expect_err(svc.propose(&id, "w1", None, &add(100)), Code::Conflict);
    assert!(e.message.contains('5'), "{}", e.message);

    // A dismissed proposal frees a slot; a duplicate never took one.
    let first = svc.proposals(&id, None).unwrap()[0].id.clone();
    svc.dismiss_proposal(&first, None, None).unwrap();
    let dup = svc.propose(&id, "w1", None, &add(1)).unwrap();
    assert_eq!(dup.status, ProposalStatus::Duplicate);
    svc.propose(&id, "w1", None, &add(101)).unwrap();
    assert_eq!(open_count(&f, &id), MAX_OPEN_PER_SESSION);

    // Board cap: 8 sessions fill 40 (w1 already holds 5).
    for s in 2..=8 {
        for i in 0..MAX_OPEN_PER_SESSION {
            svc.propose(&id, &format!("w{s}"), None, &add(1000 + s * 10 + i))
                .unwrap();
        }
    }
    assert_eq!(open_count(&f, &id), MAX_OPEN_PER_BOARD);
    let e = expect_err(svc.propose(&id, "w9", None, &add(500)), Code::Conflict);
    assert!(e.message.contains("40"), "{}", e.message);
}

#[test]
fn propose_cap_is_atomic() {
    let (f, id) = seed();
    {
        let svc = f.svc();
        let mut n = 0;
        for s in 0..8 {
            let per = if s == 7 { 4 } else { 5 };
            for _ in 0..per {
                svc.propose(&id, &format!("w{s}"), None, &add(n)).unwrap();
                n += 1;
            }
        }
        assert_eq!(open_count(&f, &id), 39);
    }
    let barrier = Arc::new(Barrier::new(2));
    let results: Vec<bool> = std::thread::scope(|sc| {
        let hs: Vec<_> = (0..2)
            .map(|k| {
                let store = f.open_again();
                let barrier = barrier.clone();
                let id = id.clone();
                sc.spawn(move || {
                    let svc = thrust_board::service::Service::new(&store, false);
                    barrier.wait();
                    svc.propose(&id, &format!("racer{k}"), None, &add(900 + k))
                        .is_ok()
                })
            })
            .collect();
        hs.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert_eq!(results.iter().filter(|ok| **ok).count(), 1, "{results:?}");
    assert_eq!(open_count(&f, &id), 40);
}

fn inbox_bodies(f: &Fixture, session: &str, board: &str) -> Vec<String> {
    f.svc()
        .inbox(session, board)
        .unwrap()
        .into_iter()
        .map(|m| m.body)
        .collect()
}

#[test]
fn accept_add_creates_task_and_notifies() {
    let (f, id) = seed();
    let svc = f.svc();
    let mut np = add(1);
    np.title = Some("Extra work!".into());
    np.depends_on_keys = vec!["rate".into()];
    let p = svc.propose(&id, "w1", None, &np).unwrap();
    let (done, view) = svc.accept_proposal(&p.id, Some("planner-1"), None).unwrap();
    assert_eq!(done.status, ProposalStatus::Accepted);
    assert_eq!(done.decided_by.as_deref(), Some("planner-1"));
    assert!(done.decided_at.is_some());
    let t = view.tasks.iter().find(|t| t.key == "extra-work").unwrap();
    assert_eq!(t.title, "Extra work!");
    assert_eq!(t.write_scope, vec!["src/p1/**".to_string()]);
    let rate = task_by_key(&svc, &id, "rate").id;
    assert_eq!(t.depends_on, vec![rate]);
    let inbox = inbox_bodies(&f, "w1", &id);
    assert!(inbox.iter().any(|b| b.contains(&p.id)), "{inbox:?}");
    assert!(event_types(&f.store, &id).contains(&"proposal.accepted".to_string()));
}

#[test]
fn accept_update_applies_edit() {
    let (f, id) = seed();
    let svc = f.svc();
    let rate = task_by_key(&svc, &id, "rate").id;
    let p = svc.propose(&id, "w1", None, &update(&rate)).unwrap();
    svc.accept_proposal(&p.id, None, None).unwrap();
    let t = svc.get_task(&rate).unwrap().unwrap();
    assert_eq!(t.title, "Add rate limiting per client");
    assert_eq!(t.acceptance, "requests are limited per client");
    assert_eq!(t.write_scope, vec!["src/limits/**".to_string()]);
}

#[test]
fn accept_refused_keeps_proposed() {
    let (f, id) = seed();
    let svc = f.svc();
    let rate = task_by_key(&svc, &id, "rate").id;
    let p = svc.propose(&id, "w1", None, &update(&rate)).unwrap();
    // The task starts running before the planner decides.
    let c = svc.claim(&id, "s9", Some(&rate), None).unwrap().unwrap();
    assert_eq!(c.status, TaskStatus::Running);
    expect_err(svc.accept_proposal(&p.id, None, None), Code::Conflict);
    let kept = &svc.proposals(&id, None).unwrap()[0];
    assert_eq!(kept.status, ProposalStatus::Proposed);

    // The related guard: a weak-vs-strong clash against an existing task.
    let hooks = task_by_key(&svc, &id, "hooks");
    let np = NewProposal {
        title: Some("Retry webhook deliveries with backoff".into()),
        acceptance: Some("deliveries are retried with backoff".into()),
        write_scope: Some(vec!["src/webhooks/**".into()]),
        ..add(1)
    };
    let guarded = svc.propose(&id, "w2", None, &np).unwrap();
    assert_eq!(guarded.status, ProposalStatus::Duplicate);
    // Force it to `proposed` to reach the accept-time guard.
    f.store
        .write(|tx| {
            tx.execute(
                "UPDATE task_proposals SET status='proposed', duplicate_of=NULL WHERE id=?1",
                [&guarded.id],
            )?;
            Ok(())
        })
        .unwrap();
    expect_err(svc.accept_proposal(&guarded.id, None, None), Code::Conflict);
    assert_eq!(
        svc.proposals(&id, Some(ProposalStatus::Proposed))
            .unwrap()
            .iter()
            .filter(|p| p.id == guarded.id)
            .count(),
        1
    );
    let (done, _) = svc
        .accept_proposal(&guarded.id, None, Some((&hooks.id, "separate work")))
        .unwrap();
    assert_eq!(done.status, ProposalStatus::Accepted);
}

#[test]
fn accept_on_finished_board_is_conflict() {
    let (f, id) = seed();
    let svc = f.svc();
    let p = svc.propose(&id, "w1", None, &add(1)).unwrap();
    svc.cancel(&id).unwrap();
    expect_err(svc.accept_proposal(&p.id, None, None), Code::Conflict);
    let kept: Proposal = svc.proposals(&id, None).unwrap().remove(0);
    assert_eq!(kept.status, ProposalStatus::Proposed);
    expect_err(svc.propose(&id, "w1", None, &add(2)), Code::Conflict);
}

#[test]
fn accept_and_dismiss_are_idempotent() {
    let (f, id) = seed();
    let svc = f.svc();
    let a = svc.propose(&id, "w1", None, &add(1)).unwrap();
    let (first, _) = svc.accept_proposal(&a.id, None, None).unwrap();
    let n = event_types(&f.store, &id).len();
    let (second, _) = svc.accept_proposal(&a.id, None, None).unwrap();
    assert_eq!(first, second);
    assert_eq!(event_types(&f.store, &id).len(), n);
    expect_err(svc.dismiss_proposal(&a.id, None, None), Code::Conflict);

    let d = svc.propose(&id, "w1", None, &add(2)).unwrap();
    let one = svc
        .dismiss_proposal(&d.id, Some("pl"), Some("not now"))
        .unwrap();
    assert_eq!(one.status, ProposalStatus::Dismissed);
    assert_eq!(one.decided_reason.as_deref(), Some("not now"));
    let n = event_types(&f.store, &id).len();
    assert_eq!(svc.dismiss_proposal(&d.id, None, None).unwrap(), one);
    assert_eq!(event_types(&f.store, &id).len(), n);
    let inbox = inbox_bodies(&f, "w1", &id);
    assert!(
        inbox.iter().any(|b| b.contains("dismissed: not now")),
        "{inbox:?}"
    );
    expect_err(svc.accept_proposal(&d.id, None, None), Code::Conflict);
}

#[test]
fn propose_ignores_done_tasks_for_duplicates() {
    let (f, id) = seed();
    let svc = f.svc();
    let hooks = task_by_key(&svc, &id, "hooks");
    force_status(&f.store, &hooks.id, "done");
    let same = NewProposal {
        title: Some(hooks.title.clone()),
        acceptance: Some(hooks.acceptance.clone()),
        write_scope: Some(hooks.write_scope.clone()),
        ..add(1)
    };
    let p = svc.propose(&id, "w1", None, &same).unwrap();
    assert_eq!(p.status, ProposalStatus::Proposed);
    assert_eq!(p.duplicate_of, None);
}

#[test]
fn dismiss_clears_a_duplicate_but_accept_refuses_it() {
    let (f, id) = seed();
    let svc = f.svc();
    let hooks = task_by_key(&svc, &id, "hooks");
    let same = NewProposal {
        title: Some(hooks.title.clone()),
        acceptance: Some(hooks.acceptance.clone()),
        write_scope: Some(hooks.write_scope.clone()),
        ..add(1)
    };
    let d = svc.propose(&id, "w1", None, &same).unwrap();
    assert_eq!(d.status, ProposalStatus::Duplicate);
    expect_err(svc.accept_proposal(&d.id, None, None), Code::Conflict);
    let out = svc.dismiss_proposal(&d.id, None, Some("dup")).unwrap();
    assert_eq!(out.status, ProposalStatus::Dismissed);
    assert_eq!(out.decided_by.as_deref(), Some("planner"));
    assert!(event_types(&f.store, &id).contains(&"proposal.dismissed".to_string()));
    let inbox = inbox_bodies(&f, "w1", &id);
    assert!(
        inbox.iter().any(|b| b.contains("dismissed: dup")),
        "{inbox:?}"
    );
}
