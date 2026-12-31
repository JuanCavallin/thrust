//! Chains of fixes and repairs of a red target on an unattended board: what counts as stuck, what
//! a replacement takes over, and when nothing automatic is left.

mod common;
mod gitrepo;
#[path = "common/merges.rs"]
mod merges;

use common::{setup, task_by_key};
use gitrepo::*;
use merges::*;
use thrust_board::service::merge::ItemState;
use thrust_board::service::unattended::stuck::Stuck;
use thrust_board::service::unattended::upkeep::Need;
use thrust_board::service::{Code, NewProposal, ProposalOp, ProposalStatus, Service};
use thrust_core::state::TaskStatus;

/// A new task with the key `title`.
fn add(svc: &Service<'_>, board: &str, title: &str, scope: &str, deps: &[&str]) {
    // Unlike each other: alike tasks are taken for duplicates.
    let acceptance = match title {
        "later" => "WHEN a page scrolls, it SHALL repaint only the exposed strip",
        _ => "WHEN DNS times out, it SHALL retry with another resolver",
    };
    let p = NewProposal {
        op: ProposalOp::Add,
        task_id: None,
        title: Some(title.into()),
        acceptance: Some(acceptance.into()),
        write_scope: Some(vec![scope.into()]),
        depends_on_keys: deps.iter().map(|d| (*d).into()).collect(),
        reason: "found while working".into(),
    };
    let p = svc.propose(board, "w1", None, &p).unwrap();
    assert_eq!(p.status, ProposalStatus::Accepted, "{title}");
}

#[test]
fn a_failed_task_is_its_fixs_business_and_ends_with_the_last_fix() {
    let (repo, f) = (Repo::new(), setup());
    let svc = f.svc();
    let b = vboard(&svc, &repo, &[("a", "src/a")], true);
    add(&svc, &b, "later", "src/later/**", &["a"]);
    let (a, _) = done(&svc, &repo, &b, "a", |wt| {
        write(wt, "RED", "x\n");
        commit_all(wt, "breaks the check");
    });
    drain(&svc, &f);
    let fix = task_by_key(&svc, &b, "a-fix-1");
    let refused = svc.resolve_stuck(&a, Stuck::Drop, "x").unwrap_err();
    assert_eq!(refused.code, Code::Conflict);
    assert!(refused.message.contains("a-fix-1"), "{}", refused.message);

    svc.block(&fix.id, "no idea").unwrap();
    add(&svc, &b, "gizmo", "src/gizmo/**", &[]);
    let how = Stuck::Replace(vec!["gizmo".into()]);
    svc.resolve_stuck(&fix.id, how, "another way").unwrap();
    for key in ["a", "a-fix-1"] {
        assert_eq!(task_by_key(&svc, &b, key).status, TaskStatus::Cancelled);
    }
    let gizmo = task_by_key(&svc, &b, "gizmo").id;
    assert_eq!(task_by_key(&svc, &b, "later").depends_on, [gizmo]);
}

#[test]
fn a_repair_can_be_replaced_but_not_dropped() {
    let (repo, f) = (Repo::new(), setup());
    let svc = f.svc();
    let (b, a) = red_target(&svc, &f, &repo, true);
    let repair = task_by_key(&svc, &b, "repair-main").id;
    svc.block(&repair, "no idea").unwrap();
    let refused = svc.resolve_stuck(&repair, Stuck::Drop, "x").unwrap_err();
    assert!(
        refused.message.contains("replace it"),
        "{}",
        refused.message
    );

    done(&svc, &repo, &b, "c", |wt| {
        write(wt, "src/c/x.txt", "x\n");
        commit_all(wt, "c");
    });
    let how = Stuck::Replace(vec!["c".into()]);
    svc.resolve_stuck(&repair, how, "c does it").unwrap();
    // The merge of what replaces the repair does not wait for the red target.
    drain(&svc, &f);
    let c = task_by_key(&svc, &b, "c").id;
    assert_eq!(item(&svc, &c).state, ItemState::Red);
    assert_eq!(item(&svc, &a).state, ItemState::Held);
}

#[test]
fn one_red_tip_gets_three_repairs_and_then_the_planner_decides() {
    let (repo, f) = (Repo::new(), setup());
    let svc = f.svc();
    let (b, a) = red_target(&svc, &f, &repo, true);
    for (key, end) in [
        ("repair-main", "failed"),
        ("repair-main-2", "failed"),
        ("repair-main-3", "cancelled"),
    ] {
        assert_eq!(need(&svc, &b, &a), Some(Need::Wait), "{key}");
        let id = task_by_key(&svc, &b, key).id;
        f.store
            .write(|tx| {
                tx.execute("UPDATE tasks SET status = ?2 WHERE id = ?1", [&id, end])?;
                Ok(())
            })
            .unwrap();
        svc.upkeep(&b).unwrap();
        drain(&svc, &f);
    }
    assert_eq!(need(&svc, &b, &a), Some(Need::Planner));
    // The ones that a new repair took the place of are over.
    let status = |key| task_by_key(&svc, &b, key).status;
    assert_eq!(status("repair-main"), TaskStatus::Cancelled);
    assert_eq!(status("repair-main-2"), TaskStatus::Cancelled);
    assert_eq!(svc.show(&b).unwrap().tasks.len(), 5, "no fourth");
}

/// A planned task is no repair because of its key.
#[test]
fn a_task_that_is_only_called_a_repair_waits_like_the_others() {
    let (repo, f) = (Repo::new(), setup());
    let svc = f.svc();
    write(&repo.root, "RED", "x\n");
    commit_all(&repo.root, "red");
    let two = [("a", "src/a"), ("repair-main", "src/r")];
    let b = vboard(&svc, &repo, &two, true);
    let mut ids = Vec::new();
    for (key, file) in [("a", "src/a/x.txt"), ("repair-main", "src/r/x.txt")] {
        let (id, _) = done(&svc, &repo, &b, key, |wt| {
            write(wt, file, "x\n");
            commit_all(wt, key);
        });
        drain(&svc, &f);
        ids.push(id);
    }
    assert_eq!(item(&svc, &ids[0]).state, ItemState::Held);
    assert_eq!(item(&svc, &ids[1]).state, ItemState::Queued);
    let repair = task_by_key(&svc, &b, "repair-main-2");
    assert_eq!(repair.status, TaskStatus::Ready);
}
