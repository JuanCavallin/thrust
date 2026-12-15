//! Repo memory service: propose, caps, reinforcement, reject and restore, list.

mod common;

use common::*;
use serde_json::json;
use tide_board::service::{Code, MemoryKind, MemoryStatus, NewMemory, ProposeOutcome, Service};
use tide_core::state::TaskStatus;

/// A board with one task; returns the board and task ids.
fn board_task(f: &Fixture, repo: &str) -> (String, String) {
    let svc = f.svc();
    let b = create(&svc, repo, "B", vec![planned("a", &[])], None)
        .board
        .id;
    let t = task_by_key(&svc, &b, "a").id;
    (b, t)
}

fn mem(title: &str, body: &str, paths: &[&str]) -> NewMemory {
    NewMemory {
        kind: MemoryKind::Fact,
        title: title.into(),
        body: body.into(),
        paths: paths.iter().map(|p| p.to_string()).collect(),
    }
}

/// A memory whose text and path share nothing with the one for any other `n`.
fn distinct(n: usize) -> NewMemory {
    mem(
        &format!("topic{n} unique{n}"),
        &format!("body{n} detail{n} about thing{n}"),
        &[&format!("src/file{n}.rs")],
    )
}

fn created(o: ProposeOutcome) -> tide_board::service::MemoryItem {
    match o {
        ProposeOutcome::Created { item } => item,
        other => panic!("expected Created, got {other:?}"),
    }
}

fn propose(svc: &Service<'_>, task: &str, session: &str, m: &NewMemory) -> ProposeOutcome {
    svc.memory_propose(task, session, m).unwrap()
}

#[test]
fn propose_creates_quarantined() {
    let f = setup();
    let (b, t) = board_task(&f, "/r");
    let svc = f.svc();
    let item = created(propose(
        &svc,
        &t,
        "s1",
        &mem(
            "Config loader",
            "Loads from the home dir",
            &["src/config.rs", "src/./home.rs"],
        ),
    ));
    assert!(item.id.starts_with("m_"));
    assert_eq!(item.status, MemoryStatus::Quarantined);
    assert_eq!(item.repo_root, "/r");
    assert_eq!(item.origin_board_id, b);
    assert_eq!(item.origin_task_id, t);
    assert_eq!(item.proposed_by, "s1");
    assert_eq!(item.reinforced, 0);
    assert_eq!(item.paths, vec!["src/config.rs", "src/home.rs"]);

    let blobs: Vec<Option<String>> = f
        .store
        .read(|c| {
            let mut st = c.prepare("SELECT blob_sha FROM memory_citations WHERE item_id = ?1")?;
            let rows = st.query_map([&item.id], |r| r.get(0))?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap();
    assert_eq!(blobs, vec![None, None]);

    let ev = events(&f.store, &b);
    let e = ev.iter().find(|e| e.1 == "memory.proposed").expect("event");
    assert_eq!(e.2.as_deref(), Some(t.as_str()));
    assert_eq!(e.3.as_deref(), Some("s1"));
    assert_eq!(e.4["id"], json!(item.id));
}

#[test]
fn propose_rejects_bad_paths() {
    let f = setup();
    let (_, t) = board_task(&f, "/r");
    let svc = f.svc();
    for bad in [
        "",
        "/abs",
        "C:\\x",
        "../up",
        "src/*.rs",
        "src/",
        "src/{a,b}.rs",
        "a?.rs",
        "a[1].rs",
        "api:src/x.rs",
    ] {
        expect_err(
            svc.memory_propose(&t, "s", &mem("T", "B", &[bad])),
            Code::Invalid,
        );
    }
    // One bad path among good ones refuses the whole item.
    expect_err(
        svc.memory_propose(&t, "s", &mem("T", "B", &["ok.rs", "../up"])),
        Code::Invalid,
    );
    expect_err(
        svc.memory_propose(&t, "s", &mem("T", "B", &[])),
        Code::Invalid,
    );
    assert!(svc.memory_list("/r", None, None).unwrap().is_empty());
}

#[test]
fn propose_limits() {
    let f = setup();
    let (_, t) = board_task(&f, "/r");
    let svc = f.svc();
    let p = ["a.rs"];
    expect_err(
        svc.memory_propose(&t, "s", &mem(&"x".repeat(121), "B", &p)),
        Code::Invalid,
    );
    expect_err(
        svc.memory_propose(&t, "s", &mem("T", &"x".repeat(1025), &p)),
        Code::Invalid,
    );
    expect_err(
        svc.memory_propose(&t, "s", &mem("", "B", &p)),
        Code::Invalid,
    );
    expect_err(
        svc.memory_propose(&t, "s", &mem("T", "", &p)),
        Code::Invalid,
    );
    expect_err(
        svc.memory_propose(&t, "s", &mem("   ", "B", &p)),
        Code::Invalid,
    );
    svc.memory_propose(&t, "s", &mem(&"x".repeat(120), &"y".repeat(1024), &p))
        .unwrap();
}

#[test]
fn propose_caps() {
    let f = setup();
    let (_, t) = board_task(&f, "/r");
    let svc = f.svc();
    for n in 0..5 {
        created(propose(&svc, &t, "s1", &distinct(n)));
    }
    let e = expect_err(svc.memory_propose(&t, "s1", &distinct(5)), Code::Conflict);
    assert!(e.message.contains('5'), "{e}");
    // Rejected rows still count.
    let first = svc.memory_list("/r", None, None).unwrap().pop().unwrap();
    svc.memory_reject(&first.id, None).unwrap();
    expect_err(svc.memory_propose(&t, "s1", &distinct(6)), Code::Conflict);

    // 7 more sessions fill the board to 40.
    for s in 2..=8 {
        for n in 0..5 {
            created(propose(&svc, &t, &format!("s{s}"), &distinct(s * 10 + n)));
        }
    }
    assert_eq!(svc.memory_list("/r", None, None).unwrap().len(), 40);
    let e = expect_err(svc.memory_propose(&t, "s9", &distinct(99)), Code::Conflict);
    assert!(e.message.contains("40"), "{e}");
}

#[test]
fn propose_strong_duplicate_reinforces() {
    let f = setup();
    let (_, t1) = board_task(&f, "/r");
    let (_, t2) = board_task(&f, "/r");
    let svc = f.svc();
    let m = mem(
        "Config loader reads home",
        "The config loader reads the home directory first",
        &["src/config.rs"],
    );
    let first = created(propose(&svc, &t1, "s1", &m));
    // Another board of the same repo, same content.
    match propose(&svc, &t2, "s2", &m) {
        ProposeOutcome::Reinforced { item } => {
            assert_eq!(item.id, first.id);
            assert_eq!(item.reinforced, 1);
        }
        other => panic!("expected Reinforced, got {other:?}"),
    }
    assert_eq!(svc.memory_list("/r", None, None).unwrap().len(), 1);

    // A rejected item is not matched.
    svc.memory_reject(&first.id, Some("wrong")).unwrap();
    let again = created(propose(&svc, &t2, "s2", &m));
    assert_ne!(again.id, first.id);
    assert_eq!(svc.memory_list("/r", None, None).unwrap().len(), 2);
}

#[test]
fn propose_unknown_or_finished_task() {
    let f = setup();
    let (_, t) = board_task(&f, "/r");
    let svc = f.svc();
    expect_err(
        svc.memory_propose("t_nope", "s", &distinct(1)),
        Code::NotFound,
    );
    for st in [TaskStatus::Done, TaskStatus::Cancelled] {
        force_status(&f.store, &t, st.as_str());
        expect_err(svc.memory_propose(&t, "s", &distinct(1)), Code::Conflict);
    }
}

#[test]
fn reject_and_restore() {
    let f = setup();
    let (b, t) = board_task(&f, "/r");
    let svc = f.svc();
    let item = created(propose(&svc, &t, "s1", &distinct(1)));
    expect_err(svc.memory_restore(&item.id), Code::Conflict); // quarantined
    let r = svc.memory_reject(&item.id, Some("not true")).unwrap();
    assert_eq!(r.status, MemoryStatus::Rejected);
    assert_eq!(r.status_reason.as_deref(), Some("not true"));
    let back = svc.memory_restore(&item.id).unwrap();
    assert_eq!(back.status, MemoryStatus::Quarantined);
    assert_eq!(
        svc.memory_get(&item.id).unwrap().status,
        MemoryStatus::Quarantined
    );

    let ev: Vec<_> = events(&f.store, &b)
        .into_iter()
        .filter(|e| e.1 == "memory.status")
        .collect();
    assert_eq!(ev.len(), 2);
    assert_eq!(ev[0].4["from"], json!("quarantined"));
    assert_eq!(ev[0].4["to"], json!("rejected"));
    assert_eq!(ev[0].4["reason"], json!("not true"));
    assert_eq!(ev[1].4["to"], json!("quarantined"));

    // Active and stale rows, set behind the service's back.
    let set = |s: &str| {
        f.store
            .write(|tx| {
                tx.execute(
                    "UPDATE memory_items SET status = ?1 WHERE id = ?2",
                    [s, &item.id],
                )?;
                Ok(())
            })
            .unwrap()
    };
    set("active");
    expect_err(svc.memory_restore(&item.id), Code::Conflict);
    set("stale");
    assert_eq!(
        svc.memory_restore(&item.id).unwrap().status,
        MemoryStatus::Quarantined
    );
    expect_err(svc.memory_get("m_nope"), Code::NotFound);
    expect_err(svc.memory_reject("m_nope", None), Code::NotFound);
}

#[test]
fn list_filters() {
    let f = setup();
    let (b1, t1) = board_task(&f, "/r");
    let (b2, t2) = board_task(&f, "/r");
    let (_, t3) = board_task(&f, "/other");
    let svc = f.svc();
    let a = created(propose(&svc, &t1, "s1", &distinct(1)));
    f.advance(10);
    let b = created(propose(&svc, &t2, "s2", &distinct(2)));
    f.advance(10);
    created(propose(&svc, &t3, "s3", &distinct(3)));
    f.advance(10);
    svc.memory_reject(&a.id, None).unwrap();

    let all = svc.memory_list("/r", None, None).unwrap();
    assert_eq!(
        all.iter().map(|i| &i.id).collect::<Vec<_>>(),
        vec![&a.id, &b.id]
    );
    let rej = svc
        .memory_list("/r", Some(MemoryStatus::Rejected), None)
        .unwrap();
    assert_eq!(rej.len(), 1);
    assert_eq!(rej[0].id, a.id);
    let on_b2 = svc.memory_list("/r", None, Some(&b2)).unwrap();
    assert_eq!(on_b2.len(), 1);
    assert_eq!(on_b2[0].id, b.id);
    assert_eq!(svc.memory_list("/r", None, Some(&b1)).unwrap().len(), 1);
    assert_eq!(svc.memory_list("/other", None, None).unwrap().len(), 1);
}

fn blobs(pairs: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(p, s)| (p.to_string(), s.to_string()))
        .collect()
}

#[test]
fn promote_marks_active_or_rejected() {
    let f = setup();
    let (b, t) = board_task(&f, "/r");
    let other = {
        let svc = f.svc();
        let b2 = create(&svc, "/r", "B2", vec![planned("z", &[])], None)
            .board
            .id;
        task_by_key(&svc, &b2, "z").id
    };
    let svc = f.svc();
    let ok = created(propose(
        &svc,
        &t,
        "s1",
        &mem("Good one", "alpha beta gamma", &["src/a.rs", "src/b.rs"]),
    ));
    let bad = created(propose(
        &svc,
        &t,
        "s1",
        &mem(
            "Bad one",
            "delta epsilon zeta",
            &["src/a.rs", "src/gone.rs"],
        ),
    ));
    let untouched = created(propose(
        &svc,
        &other,
        "s2",
        &mem("Other task", "eta theta iota", &["src/c.rs"]),
    ));
    f.store
        .write(|tx| {
            tx.execute(
                "INSERT INTO memory_exposures (item_id, task_id, at) VALUES (?1, ?2, 'x'), (?1, ?3, 'x')",
                tide_store::rusqlite::params![ok.id, t, other],
            )?;
            Ok(())
        })
        .unwrap();
    assert_eq!(
        svc.memory_paths_for_task(&t).unwrap(),
        ["src/a.rs", "src/b.rs", "src/gone.rs"]
    );

    let rep = svc
        .memory_promote(
            &t,
            "0123456789abcdef0123",
            &blobs(&[("src/a.rs", "sha-a"), ("src/b.rs", "sha-b")]),
        )
        .unwrap();
    assert_eq!(rep.promoted, std::slice::from_ref(&ok.id));
    assert_eq!(rep.rejected, std::slice::from_ref(&bad.id));

    let got = svc.memory_get(&ok.id).unwrap();
    assert_eq!(got.status, MemoryStatus::Active);
    assert!(got.promoted_at.is_some());
    let shas: Vec<Option<String>> = f
        .store
        .read(|c| {
            let mut st = c.prepare(
                "SELECT blob_sha FROM memory_citations WHERE item_id = ?1 ORDER BY path",
            )?;
            Ok(st
                .query_map([&ok.id], |r| r.get(0))?
                .collect::<Result<_, _>>()?)
        })
        .unwrap();
    assert_eq!(shas, [Some("sha-a".to_string()), Some("sha-b".to_string())]);
    let got = svc.memory_get(&bad.id).unwrap();
    assert_eq!(got.status, MemoryStatus::Rejected);
    let why = got.status_reason.unwrap();
    assert!(
        why.contains("cited path missing at 0123456789ab: src/gone.rs"),
        "{why}"
    );
    assert_eq!(
        svc.memory_get(&untouched.id).unwrap().status,
        MemoryStatus::Quarantined
    );
    let landed: Vec<(String, i64)> = f
        .store
        .read(|c| {
            let mut st =
                c.prepare("SELECT task_id, landed FROM memory_exposures ORDER BY task_id")?;
            Ok(st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<_, _>>()?)
        })
        .unwrap();
    let want = |id: &str| landed.iter().find(|(t, _)| t == id).unwrap().1;
    assert_eq!((want(&t), want(&other)), (1, 0));
    assert!(
        event_types(&f.store, &b)
            .iter()
            .any(|e| e == "memory.status")
    );
}

#[test]
fn promote_at_git_failure_leaves_items_quarantined() {
    let f = setup();
    let (_b, t) = board_task(&f, "/r");
    let svc = f.svc();
    let item = created(propose(
        &svc,
        &t,
        "s1",
        &mem("Some note", "note body", &["src/a.rs"]),
    ));
    f.store
        .write(|tx| {
            tx.execute(
                "INSERT INTO memory_exposures (item_id, task_id, at) VALUES (?1, ?2, 'x')",
                tide_store::rusqlite::params![item.id, t],
            )?;
            Ok(())
        })
        .unwrap();
    // Not a repo, and an invalid rev: both fail before anything is written.
    let not_repo = tempfile::tempdir().unwrap();
    let git = tide_git::Git::new(not_repo.path());
    for rev in ["HEAD", "--x"] {
        let e = tide_board::service::promote_at(&svc, &git, &t, rev).unwrap_err();
        assert_eq!(e.code, Code::Unavailable, "{e}");
    }
    assert_eq!(
        svc.memory_get(&item.id).unwrap().status,
        MemoryStatus::Quarantined
    );
    let landed: i64 = f
        .store
        .read(|c| Ok(c.query_row("SELECT landed FROM memory_exposures", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(landed, 0);
}
