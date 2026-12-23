//! The evidence log: append-only, settled once by thrust, and an entry about thrust itself made
//! in another repository carries no text.

mod common;
mod gitrepo;

use common::*;
use gitrepo::Repo;
use thrust_board::service::{BoardMode, log};
use thrust_core::evlog::{Check, Direction, EntryKind, Prediction, Subject, Verdict};
use thrust_store::rusqlite::params;

fn entry(choice: &str) -> log::NewEntry {
    log::NewEntry {
        subject: Subject::Repo,
        kind: EntryKind::Change,
        choice: choice.into(),
        rejected: vec!["leave it".into()],
        evidence: vec!["landing abc".into()],
        board_id: None,
        task_id: None,
        prediction: Some(Prediction {
            metric: "cause_recurrences".into(),
            direction: Direction::AtMost,
            threshold: 0.0,
            check: Check::Landings(10),
        }),
        by: "loop".into(),
    }
}

#[test]
fn an_entry_is_settled_once_and_never_rewritten() {
    let f = setup();
    let id = log::record(&f.svc(), "r", &entry("fix the lock order")).unwrap();
    assert_eq!(log::unsettled(&f.svc(), "r").unwrap().len(), 1);
    assert_eq!(
        log::settle(&f.svc(), &id, Some(1.0), Some("it came back")).unwrap(),
        Some(Verdict::Miss)
    );
    assert_eq!(log::settle(&f.svc(), &id, Some(0.0), None).unwrap(), None);
    let e = log::get(&f.svc(), &id).unwrap().unwrap();
    assert_eq!(e.result, Some(1.0));
    assert_eq!(e.lesson.as_deref(), Some("it came back"));
    assert!(log::unsettled(&f.svc(), "r").unwrap().is_empty());
    let other = log::record(&f.svc(), "r", &entry("another")).unwrap();
    for sql in [
        "UPDATE log_entries SET lesson = 'x' WHERE id = ?1",
        "UPDATE log_entries SET choice = 'x' WHERE id = ?1",
        "DELETE FROM log_entries WHERE id = ?1",
    ] {
        for id in [&id, &other] {
            let r = f
                .store
                .write(|tx| Ok::<_, thrust_store::StoreError>(tx.execute(sql, params![id])?));
            assert!(r.is_err(), "{sql}");
        }
    }
}

#[test]
fn what_could_not_be_measured_is_inconclusive() {
    let f = setup();
    let id = log::record(&f.svc(), "r", &entry("x")).unwrap();
    assert_eq!(
        log::settle(&f.svc(), &id, None, None).unwrap(),
        Some(Verdict::Inconclusive)
    );
}

#[test]
fn thrust_entries_of_another_repository_hold_no_text() {
    let f = setup();
    let repo = Repo::new();
    let key = repo.id().key;
    let mut e = entry("the merge gate is slow in C:/secret");
    e.subject = Subject::Thrust;
    assert!(log::record(&f.svc(), &key, &e).is_err());
    e.choice = "gate_timeout".into();
    e.rejected = vec![];
    e.evidence = vec!["count=3".into()];
    e.task_id = Some("t_secret".into());
    let id = log::record(&f.svc(), &key, &e).unwrap();
    let got = log::get(&f.svc(), &id).unwrap().unwrap();
    assert_eq!(got.task_id, None);
    // Stored under a hash, so this repository's own list does not show it.
    assert!(log::list(&f.svc(), &key, None, 10).unwrap().is_empty());
    // Thrust's own checkout does.
    let crates = repo.root.join("crates/thrust");
    std::fs::create_dir_all(&crates).unwrap();
    std::fs::write(crates.join("Cargo.toml"), "name = \"thrust-board\"\n").unwrap();
    assert_eq!(log::list(&f.svc(), &key, None, 10).unwrap().len(), 1);
}

#[test]
fn decisions_are_listed_beside_entries_and_lessons_become_memory() {
    let f = setup();
    let repo = Repo::new();
    let key = repo.id().key;
    let board = gitrepo::board(
        &f.svc(),
        &repo,
        BoardMode::Shared,
        None,
        &[("a", "src/a/**")],
        None,
    );
    let task = task_by_key(&f.svc(), &board, "a").id;
    f.store
        .write(|tx| {
            Ok::<_, thrust_store::StoreError>(tx.execute(
                "INSERT INTO decisions (id, board_id, task_id, question, options, default_choice,
                   verdict, one_way, status, created_at)
                 VALUES ('d1', ?1, ?2, 'which db', '[\"sqlite\",\"files\"]', 'sqlite', 'default', 0, 'open', '2026')",
                params![board, task],
            )?)
        })
        .unwrap();
    let mut e = entry("use a lock");
    e.board_id = Some(board);
    e.task_id = Some(task);
    let id = log::record(&f.svc(), &key, &e).unwrap();
    log::settle(&f.svc(), &id, Some(2.0), Some("the lock was not enough")).unwrap();
    let all = log::list(&f.svc(), &key, None, 10).unwrap();
    assert_eq!(all.len(), 2);
    let d = all.iter().find(|e| e.id == "d1").unwrap();
    assert_eq!(d.choice, "which db -> sqlite");
    assert_eq!(d.rejected, ["files"]);
    assert_eq!(
        log::list(&f.svc(), &key, Some(Subject::Thrust), 10)
            .unwrap()
            .len(),
        0
    );
    let title: String = f
        .store
        .read(|c| {
            Ok::<_, thrust_store::StoreError>(c.query_row(
                "SELECT title FROM memory_items WHERE source = 'outcome' AND repo_root = ?1",
                [&key],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(title, "Outcome: the lock was not enough");
}
