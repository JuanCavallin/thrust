//! Plan recall: similar past tasks of the request's kind as record-only cards, in `thrust plan
//! recall` and the plan brief.

mod common;
mod gitrepo;

use std::process::Command;

use common::*;
use serde_json::{Value, json};
use thrust_board::service::{BoardMode, Service, recall};
use thrust_core::plan::PlannedTask;
use thrust_store::Store;
use thrust_store::rusqlite::params;

fn task(key: &str, title: &str, acceptance: &str, scope: &str, mode: f64) -> PlannedTask {
    let mut t = planned_in(key, &[], "x");
    t.title = title.into();
    t.acceptance = acceptance.into();
    t.write_scope = vec![scope.into()];
    t.extra.insert(
        "estimate".into(),
        json!({"low": 1, "mode": mode, "high": 90}),
    );
    t
}

/// Two lexer features (one landed, one failed), a lexer fix, an unrelated feature, all with
/// outcomes; the failed one carries a note that must never reach a card.
fn seed(store: &Store, svc: &Service<'_>, board: &str) {
    let rows = [
        (
            "cache",
            "landed",
            "2026-01-01T00:00:00.000Z",
            "2026-01-01T00:40:00.000Z",
        ),
        (
            "tokens",
            "failed",
            "2026-01-01T00:00:00.000Z",
            "2026-01-01T02:00:00.000Z",
        ),
        (
            "crash",
            "landed",
            "2026-01-01T00:00:00.000Z",
            "2026-01-01T00:10:00.000Z",
        ),
        (
            "pool",
            "landed",
            "2026-01-01T00:00:00.000Z",
            "2026-01-01T00:20:00.000Z",
        ),
    ];
    for (key, outcome, start, end) in rows {
        let id = task_by_key(svc, board, key).id;
        store
            .write(|tx| {
                tx.execute(
                    "INSERT INTO task_outcomes (task_id, board_id, key, outcome, attempts,
                       started_at, at) VALUES (?1, ?2, ?3, ?4, 1, ?5, ?6)",
                    params![id, board, key, outcome, start, end],
                )?;
                tx.execute(
                    "UPDATE tasks SET note = 'SECRET NOTE about the lexer cache' WHERE id = ?1",
                    [&id],
                )?;
                Ok(())
            })
            .unwrap();
    }
}

fn tasks() -> Vec<PlannedTask> {
    vec![
        task(
            "cache",
            "Add a lexer cache",
            "the lexer caches tokens per file",
            "src/lexer/**",
            30.0,
        ),
        task(
            "tokens",
            "Add a lexer token table",
            "the lexer keeps a token table",
            "src/lexer/table.rs",
            20.0,
        ),
        task(
            "crash",
            "Fix the lexer crash on empty input",
            "the lexer handles empty input",
            "src/lexer/**",
            10.0,
        ),
        task(
            "pool",
            "Add a database pool",
            "connections are pooled",
            "src/db/**",
            15.0,
        ),
    ]
}

/// C1: the same-kind similar tasks, nothing of another kind or below the floor.
#[test]
fn recall_shows_similar_tasks_of_the_same_kind() {
    let f = setup();
    let svc = f.svc();
    let board = create(&svc, "/r", "B", tasks(), None).board.id;
    seed(&f.store, &svc, &board);
    let cards = recall::recall(&svc, "/r", "Add lexer cache eviction", Some("feature"), 3).unwrap();
    let keys: Vec<&str> = cards.iter().map(|c| c.title.as_str()).collect();
    assert_eq!(
        keys,
        ["Add a lexer cache", "Add a lexer token table"],
        "{cards:?}"
    );
    let c = &cards[0];
    assert_eq!(c.kind, "feature");
    assert_eq!(c.outcome, "landed");
    assert_eq!(c.estimate_mode, Some(30.0));
    assert_eq!(c.actual_minutes, Some(40.0));
    assert_eq!(c.scope, ["src/lexer/**"]);
    assert!(c.score > cards[1].score);
    assert_eq!(cards[1].outcome, "failed");
    // A fix asks for fixes.
    let fixes = recall::recall(&svc, "/r", "Fix the lexer crash", Some("fix"), 3).unwrap();
    assert_eq!(fixes.len(), 1);
    assert_eq!(fixes[0].title, "Fix the lexer crash on empty input");
    // Nothing similar: nothing.
    assert!(
        recall::recall(&svc, "/r", "Write the deploy runbook", Some("feature"), 3)
            .unwrap()
            .is_empty()
    );
    // Another repo's tasks stay out.
    assert!(
        recall::recall(&svc, "/other", "Add lexer cache", Some("feature"), 3)
            .unwrap()
            .is_empty()
    );
    // A named path finds the task over it even without shared words.
    let by_path = recall::recall(&svc, "/r", "touch src/db/conn.rs", Some("feature"), 3).unwrap();
    assert_eq!(by_path.len(), 1);
    assert_eq!(by_path[0].title, "Add a database pool");
}

/// C2: notes never reach a card, in the service or the CLI; the brief shows the block inside
/// untrusted content.
#[test]
fn cards_carry_no_note_text_and_the_brief_shows_them() {
    let repo = gitrepo::Repo::new();
    let db = repo.dir.path().join("board.sqlite");
    {
        let mut store = Store::open(&db, thrust_store::OpenMode::ReadWrite).unwrap();
        thrust_board::clock::install(&mut store);
        let svc = Service::new(&store, false);
        let board = svc
            .create_board(
                &repo.id(),
                &plan(tasks(), None),
                Some("B"),
                "plan.json",
                BoardMode::Shared,
                None,
                None,
            )
            .unwrap()
            .board
            .id;
        seed(&store, &svc, &board);
        let cards =
            recall::recall(&svc, &repo.id().key, "Add lexer cache", Some("feature"), 3).unwrap();
        assert!(!cards.is_empty());
        let text = serde_json::to_string(&cards).unwrap();
        assert!(!text.contains("SECRET"), "{text}");
    }
    let run = |args: &[&str]| {
        let o = Command::new(env!("CARGO_BIN_EXE_thrust"))
            .args(args)
            .current_dir(&repo.root)
            .env("THRUST_BOARD_DB", &db)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap()
    };
    let out = run(&["plan", "recall", "Add", "lexer", "cache", "--json"]);
    assert!(!out.contains("SECRET"), "{out}");
    let v: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["cards"].as_array().unwrap().len(), 2, "{v}");
    let text = run(&["plan", "recall", "Add", "lexer", "cache"]);
    assert!(text.contains("<untrusted-board-content>"), "{text}");
    assert!(text.contains("Add a lexer cache"), "{text}");

    let brief = run(&[
        "plan",
        "prompt",
        "--request",
        "Add lexer cache eviction",
        "--no-intake",
    ]);
    let at = brief.find("## Similar past work").expect("block");
    let block = &brief[at..];
    let end = block.find("</untrusted-board-content>").expect("closed");
    let block = &block[..end];
    assert!(block.contains("<untrusted-board-content>"), "{block}");
    assert!(block.contains("Add a lexer cache"), "{block}");
    assert!(!block.contains("database"), "{block}");
    assert!(!brief.contains("SECRET"), "{brief}");
    // Under 600 tokens at 4 characters each.
    assert!(block.chars().count() < 2400, "{}", block.chars().count());
    let json = run(&[
        "plan",
        "prompt",
        "--request",
        "Add lexer cache eviction",
        "--no-intake",
        "--json",
    ]);
    let v: Value = serde_json::from_str(json.trim()).unwrap();
    assert_eq!(v["recall"].as_array().unwrap().len(), 2, "{v}");
}
