//! Memory grounded on evidence: failure items from the ledger rank before agent items,
//! downvoted items stop being injected, superseded items keep their row and are never shown,
//! and a gotcha needs a signature or test id to be promoted.

mod common;
mod gitrepo;

use std::collections::BTreeMap;

use common::*;
use gitrepo::{Repo, commit_all, write};
use thrust_board::service::{
    BoardMode, MemoryKind, MemoryStatus, NewMemory, ProposeOutcome, Service, memory_for_task,
};
use thrust_store::rusqlite::{ToSql, params};

const SIG: &str = "test lexer::eof failed: index out of bounds";

fn mem(kind: MemoryKind, title: &str, body: &str, paths: &[&str]) -> NewMemory {
    NewMemory {
        kind,
        title: title.into(),
        body: body.into(),
        paths: paths.iter().map(|p| p.to_string()).collect(),
    }
}

fn created(svc: &Service<'_>, task: &str, session: &str, m: &NewMemory) -> String {
    match svc.memory_propose(task, session, m).unwrap() {
        ProposeOutcome::Created { item } => item.id,
        other => panic!("expected Created, got {other:?}"),
    }
}

fn sql(f: &Fixture, q: &str, args: &[&dyn ToSql]) {
    f.store
        .write(|tx| {
            tx.execute(q, args)?;
            Ok(())
        })
        .unwrap();
}

fn blob_map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(p, b)| ((*p).to_owned(), (*b).to_owned()))
        .collect()
}

/// C1, and a known failure becoming a `source = 'failure'` item cited at its resolution.
#[test]
fn a_failure_item_ranks_before_an_agent_item_on_the_same_scope() {
    let f = setup();
    let repo = Repo::new();
    let svc = f.svc();
    let board = gitrepo::board(
        &svc,
        &repo,
        BoardMode::Shared,
        None,
        &[
            ("a", "src/a/**"),
            ("a-fix-1", "src/a/**"),
            ("b", "src/a/**"),
            ("c", "src/a/**"),
        ],
        None,
    );
    let id = |k: &str| task_by_key(&svc, &board, k).id;
    // a and b go red the same way; a's fix lands a change to src/a/a.txt.
    for k in ["a", "b"] {
        sql(
            &f,
            "INSERT INTO evidence (task_id, session_id, kind, ok, data_json, at)
             VALUES (?1, 'runner', 'merge', 0, json_object('redSignature', ?2), 'x')",
            &[&id(k), &SIG],
        );
    }
    write(&repo.root, "src/a/a.txt", "fixed\n");
    let sha = commit_all(&repo.root, "fix");
    sql(
        &f,
        "INSERT INTO task_outcomes (task_id, board_id, key, outcome, attempts, fix_of, gate_sha, at)
         VALUES (?1, ?2, 'a-fix-1', 'landed', 1, ?3, ?4, 'x')",
        &[&id("a-fix-1"), &board, &id("a"), &sha],
    );
    // An agent item on the same file, active at HEAD.
    let blob = repo.sha("HEAD:src/a/a.txt");
    let agent = created(
        &svc,
        &id("a"),
        "s1",
        &mem(
            MemoryKind::Fact,
            "Lexer layout",
            "the lexer reads a.txt",
            &["src/a/a.txt"],
        ),
    );
    svc.memory_promote(&id("a"), "HEAD", &blob_map(&[("src/a/a.txt", &blob)]))
        .unwrap();

    let c = task_by_key(&svc, &board, "c");
    let got = memory_for_task(&svc, &thrust_git::Git::new(&repo.root), &c).unwrap();
    let ids: Vec<&str> = got.iter().map(|i| i.id.as_str()).collect();
    assert_eq!(ids.len(), 2, "{got:?}");
    assert!(ids[0].starts_with("mf_"), "the failure item first: {ids:?}");
    assert_eq!(ids[1], agent);
    let failure = &got[0];
    assert_eq!(failure.kind, MemoryKind::Gotcha);
    assert_eq!(failure.status, MemoryStatus::Active);
    assert_eq!(failure.paths, ["src/a/a.txt"]);
    assert!(failure.body.contains(&sha[..12]), "{}", failure.body);
    let (source, cited): (String, String) = f
        .store
        .read(|c| {
            Ok(c.query_row(
                "SELECT mi.source, mc.blob_sha FROM memory_items mi
                 JOIN memory_citations mc ON mc.item_id = mi.id WHERE mi.id = ?1",
                [&failure.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap();
    assert_eq!(
        (source.as_str(), cited.as_str()),
        ("failure", blob.as_str())
    );

    // Once its file changes, the failure is no longer known and its item is not shown.
    write(&repo.root, "src/a/a.txt", "changed again\n");
    commit_all(&repo.root, "later");
    let got = memory_for_task(&svc, &thrust_git::Git::new(&repo.root), &c).unwrap();
    assert!(got.iter().all(|i| !i.id.starts_with("mf_")), "{got:?}");
}

/// C2: three exposed tasks going red or blocked with no landing end an item's injection.
#[test]
fn an_item_downvoted_three_times_is_not_injected() {
    let f = setup();
    let svc = f.svc();
    let mut t = planned_in("t", &[], "a");
    t.title = "lexer rewrite".into();
    let b = create(
        &svc,
        "/r",
        "B",
        vec![t, planned("x", &[]), planned("y", &[]), planned("z", &[])],
        None,
    )
    .board
    .id;
    let [t, x, y, z] = ["t", "x", "y", "z"].map(|k| task_by_key(&svc, &b, k));
    let item = created(
        &svc,
        &t.id,
        "s1",
        &mem(
            MemoryKind::Convention,
            "Lexer tables",
            "generated",
            &["src/a/l.rs"],
        ),
    );
    svc.memory_promote(&t.id, "HEAD", &blob_map(&[("src/a/l.rs", "1")]))
        .unwrap();
    // Make it proven so the agent slot cap is not what hides it.
    sql(
        &f,
        "UPDATE memory_items SET source = 'outcome' WHERE id = ?1",
        &[&item],
    );
    for (n, task) in [&x, &y, &z].into_iter().enumerate() {
        assert_eq!(
            svc.memory_candidates(&t, 10).unwrap().len(),
            1,
            "still shown after {n} downvotes"
        );
        svc.memory_record_exposures(&task.id, std::slice::from_ref(&item))
            .unwrap();
        f.advance(1000);
        svc.block(&task.id, "stuck").unwrap();
    }
    assert!(svc.memory_candidates(&t, 10).unwrap().is_empty());
    svc.memory_sync_downvotes("/r").unwrap();
    let down: i64 = f
        .store
        .read(|c| {
            Ok(c.query_row(
                "SELECT downvotes FROM memory_items WHERE id = ?1",
                [&item],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(down, 3);
}

/// C3: a newer item on the same files and topic supersedes the older one, which keeps its row.
#[test]
fn a_superseded_item_keeps_its_row_and_is_never_injected() {
    let f = setup();
    let svc = f.svc();
    let b = create(
        &svc,
        "/r",
        "B",
        vec![planned_in("t", &[], "a"), planned_in("u", &[], "a")],
        None,
    )
    .board
    .id;
    let [t, u] = ["t", "u"].map(|k| task_by_key(&svc, &b, k));
    let old = created(
        &svc,
        &t.id,
        "s1",
        &mem(
            MemoryKind::Fact,
            "Cache size limit",
            "the cache holds 64 entries",
            &["src/a/cache.rs"],
        ),
    );
    svc.memory_promote(&t.id, "HEAD", &blob_map(&[("src/a/cache.rs", "1")]))
        .unwrap();
    let new = created(
        &svc,
        &u.id,
        "s2",
        &mem(
            MemoryKind::Fact,
            "Cache limit removed",
            "unbounded since the arena rewrite; eviction now runs on memory pressure instead",
            &["src/a/cache.rs"],
        ),
    );
    svc.memory_promote(&u.id, "HEAD", &blob_map(&[("src/a/cache.rs", "2")]))
        .unwrap();
    let (by, status): (Option<String>, String) = f
        .store
        .read(|c| {
            Ok(c.query_row(
                "SELECT superseded_by, status FROM memory_items WHERE id = ?1",
                params![old],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?)
        })
        .unwrap();
    assert_eq!(by.as_deref(), Some(new.as_str()));
    assert_eq!(status, "active", "the row is kept as it was");
    let shown: Vec<String> = svc
        .memory_candidates(&t, 10)
        .unwrap()
        .into_iter()
        .map(|i| i.id)
        .collect();
    assert_eq!(shown, [new]);
}

/// A gotcha with no signature or test id the board has seen is not promoted; one naming a
/// failing test is.
#[test]
fn a_gotcha_needs_a_linked_signature_or_test() {
    let f = setup();
    let svc = f.svc();
    let b = create(&svc, "/r", "B", vec![planned_in("t", &[], "a")], None)
        .board
        .id;
    let t = task_by_key(&svc, &b, "t");
    let loose = created(
        &svc,
        &t.id,
        "s1",
        &mem(
            MemoryKind::Gotcha,
            "Watch the lexer",
            "it is fragile",
            &["src/a/l.rs"],
        ),
    );
    sql(
        &f,
        "INSERT INTO test_results (merge_item, task_id, test_id, outcome, attempt, recorded_at)
         VALUES ('m', ?1, 'lexer::eof_at_end', 'fail', 1, 'x')",
        &[&t.id],
    );
    let linked = created(
        &svc,
        &t.id,
        "s2",
        &mem(
            MemoryKind::Gotcha,
            "Trailing newline",
            "lexer::eof_at_end fails without one",
            &["src/a/m.rs"],
        ),
    );
    svc.memory_promote(
        &t.id,
        "HEAD",
        &blob_map(&[("src/a/l.rs", "1"), ("src/a/m.rs", "2")]),
    )
    .unwrap();
    assert_eq!(
        svc.memory_get(&loose).unwrap().status,
        MemoryStatus::Rejected
    );
    assert_eq!(
        svc.memory_get(&linked).unwrap().status,
        MemoryStatus::Active
    );
}
