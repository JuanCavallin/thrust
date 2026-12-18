//! Calibration loops: the per-repo tier router and the token, context and startup calibration
//! per task shape. Both stay inactive (suggest and predict nothing) below their sample
//! thresholds.

mod common;

use common::*;
use serde_json::json;
use thrust_board::service::calibrate::{MIN_TOKEN_SAMPLES, tier_advice};
use thrust_core::plan::PlannedTask;
use thrust_core::router::MIN_SIMILAR;
use thrust_store::rusqlite;

const REPO: &str = "repo";

fn shaped(key: &str, tier: &str, effort: Option<&str>) -> PlannedTask {
    let mut t = planned_in(key, &[], "core");
    t.write_scope = vec!["crates/core/src/a.rs".into(), "crates/core/src/b.rs".into()];
    t.extra.insert("tier".into(), json!(tier));
    if let Some(e) = effort {
        t.extra.insert("effort".into(), json!(e));
    }
    t.extra
        .insert("estimate".into(), json!({"low": 5, "mode": 10, "high": 20}));
    t
}

/// Marks a task done with an outcome (landed with `attempts`, or failed) and one finished
/// headless session of 20 minutes, `tokens` and `peak` context, whose first step came 2
/// minutes in.
fn finish(f: &Fixture, board: &str, key: &str, attempts: u32, tokens: i64, peak: i64) {
    let t = task_by_key(&f.svc(), board, key);
    force_status(&f.store, &t.id, "done");
    f.store
        .write(|tx| {
            tx.execute(
                "INSERT OR IGNORE INTO runs (id, board_id, pid, started_at, workers)
                 VALUES ('run-' || ?1, ?1, 1, '2026-01-01T00:00:00.000Z', 2)",
                [board],
            )?;
            tx.execute(
                "INSERT INTO run_sessions (id, run_id, task_id, worktree, started_at, ended_at,
                   tokens_in, tokens_out, peak_ctx_tokens)
                 VALUES ('s-' || ?1, 'run-' || ?2, ?1, 'wt', '2026-01-01T00:00:00.000Z',
                   '2026-01-01T00:20:00.000Z', ?3, 0, ?4)",
                rusqlite::params![t.id, board, tokens, peak],
            )?;
            tx.execute(
                "INSERT INTO run_steps (session_id, at, tool, summary)
                 VALUES ('s-' || ?1, '2026-01-01T00:02:00.000Z', 'Read', 'x')",
                [&t.id],
            )?;
            tx.execute(
                "INSERT INTO task_outcomes (task_id, board_id, key, outcome, attempts, at)
                 VALUES (?1, ?2, ?3, ?4, ?5, '2026-01-01T01:00:00.000Z')",
                rusqlite::params![
                    t.id,
                    board,
                    key,
                    if attempts > 0 { "landed" } else { "failed" },
                    attempts.max(1)
                ],
            )?;
            Ok(())
        })
        .unwrap();
}

#[test]
fn router_suggests_a_cheaper_tier_once_it_has_the_data_and_not_before() {
    let f = setup();
    // Five frontier tasks and five cheap tasks of one shape: cheap lands first try 4 of 5.
    let mut tasks: Vec<PlannedTask> = (0..5)
        .map(|i| shaped(&format!("f{i}"), "frontier", None))
        .collect();
    tasks.extend((0..5).map(|i| shaped(&format!("c{i}"), "cheap", Some("high"))));
    let board = create(&f.svc(), REPO, "past", tasks, None).board.id;
    for i in 0..5 {
        finish(&f, &board, &format!("f{i}"), 1, 1000, 50_000);
    }
    for i in 0..4 {
        finish(&f, &board, &format!("c{i}"), 1, 1000, 50_000);
    }

    let new = plan(vec![shaped("next", "frontier", None)], None);
    // Four cheap samples: the router keeps the plan's tier.
    let history = f.svc().tier_history(REPO).unwrap();
    assert_eq!(history.len(), 9);
    let advice = tier_advice(&new, &history);
    assert!(advice.is_empty(), "{advice:?}");

    // The fifth cheap task needed a second gate attempt: 4/5 = 80% still qualifies.
    finish(&f, &board, "c4", 2, 1000, 50_000);
    let history = f.svc().tier_history(REPO).unwrap();
    assert_eq!(history.iter().filter(|p| p.first_try).count(), 9);
    let advice = tier_advice(&new, &history);
    assert_eq!(advice.len(), 1, "{advice:?}");
    let s = &advice[0].suggestion;
    assert_eq!(
        (s.tier.as_str(), s.effort.as_deref()),
        ("cheap", Some("high"))
    );
    assert_eq!((s.samples, s.similar), (MIN_SIMILAR, 10));
    assert_eq!(advice[0].plan_tier.as_deref(), Some("frontier"));

    // A plan that already asks for the suggestion gets no advice; another repo gets none.
    let same = plan(vec![shaped("next", "cheap", Some("high"))], None);
    assert!(tier_advice(&same, &history).is_empty());
    assert!(f.svc().tier_history("other").unwrap().is_empty());
}

#[test]
fn token_calibration_predicts_per_shape_only_with_enough_samples() {
    let f = setup();
    let tasks: Vec<PlannedTask> = (0..MIN_TOKEN_SAMPLES)
        .map(|i| shaped(&format!("t{i}"), "standard", None))
        .collect();
    let board = create(&f.svc(), REPO, "past", tasks, None).board.id;
    for i in 0..MIN_TOKEN_SAMPLES - 1 {
        finish(
            &f,
            &board,
            &format!("t{i}"),
            1,
            1000 * (i as i64 + 1),
            40_000,
        );
    }
    let new = plan(vec![shaped("next", "standard", None)], None);
    let cal = f.svc().token_calibration(REPO).unwrap();
    assert!(cal.shapes.is_empty(), "{cal:?}");
    assert!(cal.predicted_tokens(&new).is_empty());
    assert!(cal.predicted_ctx(&new).is_empty());

    finish(
        &f,
        &board,
        &format!("t{}", MIN_TOKEN_SAMPLES - 1),
        1,
        9000,
        60_000,
    );
    let cal = f.svc().token_calibration(REPO).unwrap();
    assert_eq!(cal.shapes.len(), 1, "{cal:?}");
    let c = cal.shapes.values().next().unwrap();
    assert_eq!(c.samples, MIN_TOKEN_SAMPLES);
    // Tokens 1000, 2000, 3000, 4000, 9000: median 3000.
    assert_eq!(c.tokens, 3000);
    assert_eq!(c.peak_ctx, Some(40_000));
    assert!((c.startup_min.unwrap() - 2.0).abs() < 1e-6, "{c:?}");
    // 20 measured minutes against a 10-minute estimate.
    assert!((c.estimate_ratio.unwrap() - 2.0).abs() < 1e-6, "{c:?}");
    assert_eq!(c.estimate_samples, MIN_TOKEN_SAMPLES);
    assert_eq!(cal.predicted_tokens(&new)["next"], 3000);
    assert_eq!(cal.predicted_ctx(&new)["next"], 40_000);

    // A task of another shape predicts nothing.
    let mut other = planned_in("web", &[], "web");
    other.write_scope = vec!["web/app.ts".into()];
    assert!(cal.predicted_tokens(&plan(vec![other], None)).is_empty());
}
